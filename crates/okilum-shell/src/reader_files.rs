//! Explicit attachment previews and file actions; no external app opens on selection.
use super::*;
use crate::platform::labels::Os;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod heic;
mod json_associations;
mod live;
#[path = "reader_single_folder_watch.rs"]
mod single_folder_watch;
#[cfg(all(test, target_os = "macos"))]
mod sips_reference;

#[derive(Clone, Copy)]
pub(crate) enum FileAction {
    Reveal,
    Absolute,
    Relative,
    Wiki,
    Open,
    QuickLook,
    /// The system terminal in the item's folder, or its file's folder (#2837).
    Terminal,
}

/// The menu and catalog label of [`FileAction::Terminal`].
pub(crate) const TERMINAL_LABEL: &str = "Open in terminal";

pub(crate) fn checked_path(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    let root = root.canonicalize()?;
    let path = root.join(rel).canonicalize()?;
    anyhow::ensure!(
        path.starts_with(&root),
        okilum_core::note_symlink::OUTSIDE_UNAVAILABLE
    );
    Ok(path)
}

pub(crate) fn run(action: FileAction, root: &Path, rel: &str, window: &mut Window, cx: &mut App) {
    let result = (|| -> anyhow::Result<()> {
        let path = checked_path(root, rel)?;
        let copied = match action {
            FileAction::Reveal => {
                reveal(&path, window, cx);
                None
            }
            FileAction::Terminal => {
                super::project_terminal::open_folder(&path, root, window, cx);
                None
            }
            FileAction::Open => {
                cx.open_url(
                    url::Url::from_file_path(&path)
                        .map_err(|_| anyhow::anyhow!("Invalid file path"))?
                        .as_str(),
                );
                None
            }
            FileAction::QuickLook => {
                #[cfg(target_os = "macos")]
                {
                    // qlmanage delegates to the native Quick Look preview service.
                    // The path is a separate argument, never shell text.
                    let mut child = std::process::Command::new("/usr/bin/qlmanage")
                        .arg("-p")
                        .arg(&path)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()?;
                    cx.background_executor()
                        .spawn(async move {
                            let _ = child.wait();
                        })
                        .detach();
                }
                #[cfg(not(target_os = "macos"))]
                anyhow::bail!("Quick Look is available on macOS");
                #[cfg(target_os = "macos")]
                {
                    None
                }
            }
            FileAction::Absolute | FileAction::Relative | FileAction::Wiki => {
                copied_text(action, rel, &path)
            }
        };
        if let Some(text) = copied {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            reader_toast::transient("Copied", window, cx);
        }
        Ok(())
    })();
    if let Err(error) = result {
        reader_toast::error(format!("File action failed: {error}"), window, cx);
    }
}

/// What a «Copy …» action puts on the clipboard; `path` is the checked, canonical
/// file. The absolute path is the plain one the user knows, not `\\?\C:\…` (#1391).
fn copied_text(action: FileAction, rel: &str, path: &Path) -> Option<String> {
    match action {
        FileAction::Absolute => Some(okilum_core::vault::display_path(path)),
        FileAction::Relative => Some(rel.to_owned()),
        FileAction::Wiki => Some(format!("[[{rel}|{}]]", Vault::title_of(rel))),
        FileAction::Reveal | FileAction::Open | FileAction::QuickLook | FileAction::Terminal => {
            None
        }
    }
}

/// How a copied `okilum:` link names its document (#1414, #1439). Every
/// «Copy … link» passes the scope of the window it was pressed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkScope {
    /// A vault window: `okilum://v/<folder>/<path>?vault_id=…`.
    Vault,
    /// A single-file view: `okilum://file/<absolute path>`. Its folder is
    /// not a vault, so the link never names it as one.
    SingleFile,
}

impl LinkScope {
    pub(crate) fn of(single_file: bool) -> Self {
        if single_file {
            Self::SingleFile
        } else {
            Self::Vault
        }
    }
}

/// The copied link to `rel` (in the window's `root`) at `position`: the one
/// builder behind every «Copy … link» (docs/deep-links.md). Call it from the
/// Copy action itself, never while building a menu: in a vault, the first
/// Copy creates the vault's link identity (`.okilum/link-identity.json`).
/// A path that cannot be written losslessly is refused before anything is
/// written; on any error the clipboard and the vault stay as they were.
pub(crate) fn copy_link(
    root: &Path,
    rel: &str,
    scope: LinkScope,
    position: &okilum_core::deep_link::Position,
) -> anyhow::Result<String> {
    use okilum_core::deep_link::{build_file_copy, build_vault_copy, NotEncodable};
    match scope {
        LinkScope::SingleFile => Ok(build_file_copy(&checked_path(root, rel)?, position)?),
        LinkScope::Vault => {
            let vault = root
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(NotEncodable::Path)?;
            // Refuse an unencodable link before the identity is written.
            build_vault_copy(vault, &uuid::Uuid::nil().to_string(), rel, position)?;
            let id = okilum_core::vault_link_identity::for_copy(root)?;
            Ok(build_vault_copy(vault, &id, rel, position)?)
        }
    }
}

/// [`copy_link`] onto the clipboard, with its toast.
pub(crate) fn copy_link_to_clipboard(
    root: &Path,
    rel: &str,
    scope: LinkScope,
    position: &okilum_core::deep_link::Position,
    window: &mut Window,
    cx: &mut App,
) {
    match copy_link(root, rel, scope, position) {
        Ok(link) => {
            cx.write_to_clipboard(ClipboardItem::new_string(link));
            reader_toast::transient("Link copied", window, cx);
        }
        Err(error) => reader_toast::error(format!("Link not copied: {error:#}"), window, cx),
    }
}

/// «Copy Okilum link» for the file or note `rel`.
fn okilum_link_item(root: &Path, rel: &str, scope: LinkScope) -> PopupMenuItem {
    let (root, rel) = (root.to_path_buf(), rel.to_owned());
    PopupMenuItem::new("Copy Okilum link").on_click(move |_, window, cx| {
        copy_link_to_clipboard(&root, &rel, scope, &Default::default(), window, cx)
    })
}

/// Shows the item in the platform file manager; a failure of every route is
/// reported rather than left as a silent no-op.
pub(crate) fn reveal(path: &Path, window: &mut Window, cx: &mut App) {
    // Explorer is handed the plain form, not `\\?\C:\…` (#1391).
    let task = crate::platform::reveal::reveal_path(&okilum_core::vault::plain_path(path), cx);
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = task.await {
                let _ = cx.update(|window, cx| {
                    reader_toast::error(format!("File action failed: {error:#}"), window, cx)
                });
            }
        })
        .detach();
}

pub(crate) fn menu(
    mut menu: PopupMenu,
    root: PathBuf,
    rel: String,
    scope: LinkScope,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    // Installed editors first, next to «Open with default app» (#873).
    menu = super::open_in::submenu(menu, root.clone(), rel.clone(), window, cx);
    for item in row_items(&root, &rel, scope) {
        menu = menu.item(item);
    }
    #[cfg(target_os = "macos")]
    {
        menu = menu.item(
            PopupMenuItem::new("Quick Look")
                .action(Box::new(super::QuickLookFile))
                .on_click(move |_, window, cx| run(FileAction::QuickLook, &root, &rel, window, cx)),
        );
    }
    menu
}

/// The file actions of the menu for `rel`; every click acts on `rel`, the item
/// the menu was opened on, not on the open note.
fn row_items(root: &Path, rel: &str, scope: LinkScope) -> Vec<PopupMenuItem> {
    let actions = [
        (Os::CURRENT.reveal(), FileAction::Reveal),
        (TERMINAL_LABEL, FileAction::Terminal),
        ("Copy absolute path", FileAction::Absolute),
        ("Copy vault path", FileAction::Relative),
        ("Copy wikilink", FileAction::Wiki),
    ];
    let mut items: Vec<PopupMenuItem> = actions
        .into_iter()
        .map(|(label, action)| {
            let (root, rel) = (root.to_path_buf(), rel.to_owned());
            // The bound Reader action only shows its key; the click acts on this row.
            // «Copy vault path» shows none: its shortcut copies the open note,
            // not this row (#1733).
            let item = match action {
                FileAction::Reveal => PopupMenuItem::new(label).action(Box::new(super::RevealFile)),
                FileAction::Terminal => PopupMenuItem::new(label)
                    .action(Box::new(super::project_terminal::OpenInTerminal)),
                _ => PopupMenuItem::new(label),
            };
            item.on_click(move |_, window, cx| run(action, &root, &rel, window, cx))
        })
        .collect();
    items.push(okilum_link_item(root, rel, scope));
    items.push(PopupMenuItem::new("Open with default app").on_click({
        let (root, rel) = (root.to_path_buf(), rel.to_owned());
        move |_, window, cx| run(FileAction::Open, &root, &rel, window, cx)
    }));
    items
}

pub(crate) struct FilePreview {
    pub rel: String,
    pub path: PathBuf,
    pub details: String,
    pub image: bool,
    pub unavailable: Option<String>,
    pub image_cache: Option<Entity<RetainAllImageCache>>,
    live_identity: Arc<()>,
    _live: Option<Task<()>>,
    /// The inline reader for a PDF (#477); replaces the file card.
    pub pdf: Option<Entity<reader_pdf::PdfViewer>>,
    pub text: Option<Entity<reader_plain_text::PlainTextPreview>>,
    /// Source code with syntax highlighting (#998).
    pub code: Option<Entity<reader_code_file::CodePreview>>,
    html: Option<Entity<reader_html::HtmlPreview>>,
    html_source: bool,
    /// A ZIP archive's entries, previews and extraction (#996).
    pub archive: Option<Entity<reader_archive::ArchivePreview>>,
    /// A HAR capture's requests (#2836). Its Source view is `code`.
    pub har: Option<Entity<reader_har::HarView>>,
    pub audio: Option<Entity<reader_audio::AudioView>>,
    pub canvas: Option<Entity<reader_canvas::CanvasView>>,
    pub drawing: Option<Entity<reader_drawing::FileHandle>>,
    #[cfg(any(target_os = "macos", all(test, unix)))]
    pub thumbnail: Option<Entity<reader_thumbnail::Thumbnail>>,
    /// The log view, for a log opened in the quick viewer (#602).
    pub log: Option<Entity<reader_log::LogView>>,
    /// A saved virtual log definition, using the same source UI as Logs.
    pub virtual_log: Option<Entity<reader_log::virtual_sources::Panel>>,
    /// Rich preview card for `.url` Internet Shortcut files (#3288).
    pub url: Option<Entity<reader_url::UrlPreview>>,
}
impl FilePreview {
    pub fn load(root: &Path, rel: &str) -> anyhow::Result<Self> {
        let path = checked_path(root, rel)?;
        let meta = std::fs::metadata(&path)?;
        anyhow::ensure!(meta.is_file(), "Choose a file to preview");
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        Ok(Self {
            #[cfg(any(target_os = "macos", all(test, unix)))]
            thumbnail: None,
            pdf: None,
            log: None,
            virtual_log: None,
            url: None,
            text: None,
            unavailable: None,
            image_cache: None,
            live_identity: Arc::new(()),
            _live: None,
            archive: None,
            har: None,
            audio: None,
            canvas: None,
            drawing: None,
            code: None,
            html: None,
            html_source: false,
            rel: rel.into(),
            path,
            details: live::metadata_label(&ext, &meta),
            image: ["svg", "png", "jpg", "jpeg", "gif", "webp", "bmp"].contains(&ext.as_str())
                || (cfg!(any(target_os = "macos", target_os = "linux", windows))
                    && ["heic", "heif"].contains(&ext.as_str())),
        })
    }
}

impl FilePreview {
    pub(super) fn visible_code(&self) -> Option<&Entity<reader_code_file::CodePreview>> {
        self.code
            .as_ref()
            .filter(|_| self.html.is_none() || self.html_source)
    }

    /// Moves keyboard focus to the shown viewer (#2957): a log takes it in its
    /// own view, as on opening; every other viewer gives it to `reader`, the
    /// Reader's own handle, which the viewer's element tracks and which
    /// carries the Reader key contexts. Callers decide whether focus moves at
    /// all; Maximize and a panel hide leave drawn focus alone.
    pub(crate) fn focus(&self, reader: &FocusHandle, window: &mut Window, cx: &mut App) {
        if let Some(log) = self.log.as_ref().filter(|_| self.unavailable.is_none()) {
            let focus = log.read(cx).focus_handle().clone();
            if !focus.contains_focused(window, cx) {
                focus.focus(window, cx);
            }
            return;
        }
        if let Some(audio) = self.audio.as_ref().filter(|_| self.unavailable.is_none()) {
            let focus = audio.read(cx).focus_handle().clone();
            if !focus.contains_focused(window, cx) {
                focus.focus(window, cx);
            }
            return;
        }
        reader.focus(window, cx);
    }
}

impl Reader {
    /// An outside-vault link offers an explicit action without loading the file
    /// into the vault or launching anything as a side effect of link activation.
    pub(crate) fn outside_file_menu(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(raw) = url.strip_prefix("okilum://outside-file/") else {
            return;
        };
        let path = PathBuf::from(okilum_core::document_links::decode(raw));
        if !path.is_absolute() || !path.is_file() {
            return;
        }
        let label = format!(
            "Reveal {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        let copy = okilum_core::vault::display_path(&path);
        let popup = PopupMenu::build(window, cx, move |menu, _, _| {
            let path = path.clone();
            let copy = copy.clone();
            menu.item(PopupMenuItem::new("Open with default app").on_click({
                let path = path.clone();
                move |_, _, cx| okilum_shell_platform::child_dir::open_with_default_app(&path, cx)
            }))
            .item(
                PopupMenuItem::new(label.clone())
                    .on_click(move |_, window, cx| reveal(&path, window, cx)),
            )
            .item(
                PopupMenuItem::new("Copy absolute path").on_click(move |_, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    reader_toast::transient("Copied", window, cx);
                }),
            )
        });
        cx.subscribe(&popup, |this, _, _: &DismissEvent, cx| {
            this.file_menu = None;
            cx.notify();
        })
        .detach();
        popup.focus_handle(cx).focus(window, cx);
        self.file_menu = Some((popup, window.mouse_position()));
        cx.notify();
    }

    pub(crate) fn file_link_menu(
        &mut self,
        url: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // #2025: every link offers its full address and its text; a file in
        // the vault adds its file actions below them.
        let address = self.link_address(url);
        let text = self.pressed_link_text(url);
        let resolved = !self.pane.prepared_links.get(url).is_some_and(|state| {
            state.status != okilum_core::document_links::prepared::LinkStatus::Resolved
        });
        let action_url = self
            .pane
            .prepared_links
            .get(url)
            .and_then(|s| s.action_url.as_deref())
            .unwrap_or(url);
        let split_url = (resolved && action_url.starts_with(WIKI_SCHEME)).then(|| url.to_owned());
        let rel = action_url
            .strip_prefix("okilum://attachment/")
            .map(okilum_core::document_links::decode)
            .or_else(|| {
                action_url
                    .strip_prefix(WIKI_SCHEME)
                    .map(|s| split_open_url(s).0)
            });
        let rel = rel.filter(|_| resolved);
        if rel.is_none() && text.is_none() && address.is_none() {
            return;
        }
        let root = self.vault_root.clone();
        let scope = self.link_scope();
        let reader = cx.entity().downgrade();
        let selection = reader_read_menu::snapshot(self, cx);
        let popup = PopupMenu::build(window, cx, move |mut m, window, cx| {
            let address = address.clone();
            let address_root = root.clone();
            m = m.item(
                PopupMenuItem::new("Copy link address")
                    .disabled(address.is_none())
                    .on_click(move |_, window, cx| {
                        if let Some(address) = &address {
                            address.copy(&address_root, scope, window, cx);
                        }
                    }),
            );
            if let Some(text) = text.clone() {
                m = m.item(
                    PopupMenuItem::new("Copy link text").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()))
                    }),
                );
            }
            m = reader_read_menu::selection(m.separator(), &reader, selection.clone());
            if let Some(url) = split_url.clone() {
                let reader = reader.clone();
                m = m
                    .separator()
                    .item(
                        PopupMenuItem::new("Open in Split").on_click(move |_, window, cx| {
                            reader_link_navigation::handle_link_to(
                                &reader,
                                &url,
                                reader_pane::Destination::Beside,
                                window,
                                cx,
                            );
                        }),
                    );
            }
            match rel.clone() {
                Some(rel) => menu(m.separator(), root.clone(), rel, scope, window, cx),
                None => m,
            }
        });
        cx.subscribe(&popup, |this, _, _: &DismissEvent, cx| {
            this.file_menu = None;
            cx.notify();
        })
        .detach();
        popup.focus_handle(cx).focus(window, cx);
        self.file_menu = Some((popup, position));
        cx.notify();
    }
    pub(crate) fn file_action(
        &self,
        action: FileAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel = if self.tree_focus.is_focused(window) {
            self.tree.cursor.as_deref().unwrap_or(self.selected_file())
        } else {
            self.selected_file()
        };
        run(action, &self.vault_root, rel, window, cx);
    }

    /// How links copied in this window name their document (#1439).
    pub(crate) fn link_scope(&self) -> LinkScope {
        LinkScope::of(self.single_file)
    }

    /// The note ⋯ menu's «Copy Okilum link»: the open note or file.
    pub(crate) fn copy_document_link(&self, window: &mut Window, cx: &mut Context<Self>) {
        copy_link_to_clipboard(
            &self.vault_root,
            self.selected_file(),
            self.link_scope(),
            &Default::default(),
            window,
            cx,
        );
    }

    pub(crate) fn selected_file(&self) -> &str {
        self.pane
            .file_preview
            .as_ref()
            .map(|p| p.rel.as_str())
            .unwrap_or(&self.pane.current_rel)
    }
    pub(crate) fn preview_file(&mut self, rel: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A deleted note asks before its contents are left behind (#1986).
        if self.leaving_deleted_note(Some(rel), cx) {
            let retry = rel.to_owned();
            let history = self.pane.navigation.history_nav;
            self.ask_leaving_deleted_note(
                Box::new(move |this, window, cx| {
                    let outer = std::mem::replace(&mut this.pane.navigation.history_nav, history);
                    this.preview_file(&retry, window, cx);
                    this.pane.navigation.history_nav = outer;
                }),
                window,
                cx,
            );
            return;
        }
        if !self.save_source(cx) {
            return;
        }
        match FilePreview::load(&self.vault_root, rel) {
            Ok(preview) => {
                self.ui_state.now_page = false;
                // Read before this choice moves focus to the document.
                let tree_had_focus = self.tree_focus.contains_focused(window, cx);
                self.cancel_pending_landing();
                self.pane.navigation.preparation_generation =
                    self.pane.navigation.preparation_generation.wrapping_add(1);
                self.pane.table_overlay = None;
                if let Some(index) = self.pane.navigation.history_nav {
                    self.pane.navigation.history_ix = index;
                } else if self
                    .pane
                    .navigation
                    .history
                    .get(self.pane.navigation.history_ix)
                    .map(String::as_str)
                    != Some(rel)
                {
                    self.pane.navigation.push_history(rel.into());
                }
                let mut preview = preview;
                if okilum_core::excalidraw::is_drawing(rel) {
                    let reader_edit = cx.entity().downgrade();
                    let reader_notify = reader_edit.clone();
                    preview.drawing = Some(cx.new(|_| {
                        reader_drawing::FileHandle::new(
                            Rc::new(move |path, window, cx| {
                                let _ = reader_edit
                                    .update(cx, |reader, cx| reader.edit_drawing(path, window, cx));
                            }),
                            Rc::new(move |cx| {
                                let _ = reader_notify.update(cx, |_, cx| cx.notify());
                            }),
                        )
                    }));
                }
                self.observe_preview_file(&mut preview, window, cx);
                if reader_canvas::eligible(&preview.path) {
                    let reader = cx.entity().downgrade();
                    preview.canvas = Some(cx.new(|cx| {
                        reader_canvas::CanvasView::new(
                            self.vault_root.clone(),
                            rel.into(),
                            Rc::new(move |url, window, cx| {
                                handle_link(&reader, &url, window, cx);
                            }),
                            cx,
                        )
                    }));
                }
                if reader_audio::eligible(&preview.path) {
                    preview.audio = Some(cx.new(|cx| {
                        reader_audio::AudioView::new_file(
                            self.vault_root.clone(),
                            rel.into(),
                            window,
                            cx,
                        )
                    }));
                }
                if reader_pdf::is_pdf(rel) {
                    let path = preview.path.clone();
                    let root = self.vault_root.clone();
                    let viewer = cx.new(|cx| {
                        reader_pdf::PdfViewer::new(path, window, cx).with_write_root(root)
                    });
                    cx.subscribe(&viewer, |_, _, _: &reader_pdf::AvailabilityChanged, cx| {
                        cx.notify()
                    })
                    .detach();
                    preview.pdf = Some(viewer);
                }
                // Structured logs take precedence in both vault and quick-file mode.
                if reader_log::virtual_sources::eligible(&preview.path) {
                    preview.virtual_log = Some(reader_log::virtual_sources::embedded(
                        self.vault_root.clone(),
                        preview.path.clone(),
                        self.session_directory.clone(),
                        window,
                        cx,
                    ));
                } else if okilum_core::log::is_log_path(&preview.path) {
                    let (rel, path) = (rel.to_owned(), preview.path.clone());
                    let filters = self
                        .pane
                        .file_preview
                        .as_ref()
                        .filter(|old| old.path == path)
                        .and_then(|old| old.log.as_ref())
                        .map(|old| old.read(cx).filter_view_state());
                    let view = cx.new(|cx| {
                        let mut view =
                            reader_log::LogView::indexing(rel, path, window, cx).without_header();
                        if let Some(filters) = filters {
                            view.restore_filter_view(filters, window, cx);
                        }
                        view
                    });
                    view.read(cx).focus_handle().clone().focus(window, cx);
                    preview.log = Some(view);
                } else if reader_har::eligible(rel) {
                    let (root, path) = (self.vault_root.clone(), preview.path.clone());
                    let reader = cx.entity().downgrade();
                    preview.har = Some(cx.new(|cx| {
                        reader_har::HarView::new(
                            root,
                            rel.into(),
                            path,
                            Rc::new(move |source, window, cx| {
                                let _ = reader.update(cx, |reader, cx| {
                                    reader.show_har_source(source, window, cx)
                                });
                            }),
                            window,
                            cx,
                        )
                    }));
                } else if reader_archive::eligible(rel) {
                    let path = preview.path.clone();
                    preview.archive =
                        Some(cx.new(|cx| reader_archive::ArchivePreview::new(path, window, cx)));
                } else if reader_url::eligible(rel) {
                    let path = preview.path.clone();
                    let details = preview.details.clone();
                    preview.url = Some(cx.new(|cx| reader_url::UrlPreview::new(path, details, cx)));
                } else if reader_code_file::eligible(rel) {
                    let (root, path) = (self.vault_root.clone(), preview.path.clone());
                    if !self.single_file && reader_html::eligible(rel) {
                        preview.html = Some(cx.new(|cx| {
                            reader_html::HtmlPreview::new(
                                path.clone(),
                                |source| {
                                    let text = okilum_paste::html_to_text(source);
                                    let lines = text.body.into_iter().map(|line| {
                                        (line.heading_level, line.list_depth, line.text)
                                    });
                                    (text.title, lines.collect())
                                },
                                cx,
                            )
                        }));
                    }
                    preview.code = Some(cx.new(|cx| {
                        reader_code_file::CodePreview::new(root, rel.into(), path, window, cx)
                            .without_header()
                    }));
                } else if reader_plain_text::eligible(rel) {
                    preview.text = Some(cx.new(|cx| {
                        reader_plain_text::PlainTextPreview::new(
                            self.vault_root.clone(),
                            rel.into(),
                            preview.path.clone(),
                            cx,
                        )
                    }));
                }
                #[cfg(target_os = "macos")]
                if preview.pdf.is_none()
                    && preview.log.is_none()
                    && preview.text.is_none()
                    && preview.code.is_none()
                    && preview.archive.is_none()
                    && preview.url.is_none()
                    && preview.har.is_none()
                    && !reader_media::is_video(&preview.path)
                    && preview.audio.is_none()
                    && preview.canvas.is_none()
                    && reader_thumbnail::eligible(rel)
                {
                    preview.thumbnail = Some(cx.new(|cx| {
                        reader_thumbnail::Thumbnail::new(self.vault_root.clone(), rel.into(), cx)
                    }));
                }
                let log = preview.log.is_some();
                let audio_focus = preview
                    .audio
                    .as_ref()
                    .map(|audio| audio.read(cx).focus_handle().clone());
                self.pane.file_preview = Some(preview);
                self.resolve_json_viewer(tree_had_focus, window, cx);
                // The notes linking here are this file's, never the last note's (#2885).
                self.set_backlinks(self.vault.backlinks(rel), true);
                self.pane.find_open = false;
                self.link_notice = None;
                self.remember_source_mode();
                self.pane.editing = None;
                if reader_delimited::editable(rel) {
                    self.discover_source_recovery(cx);
                }
                self.show_window_title(Some(self.selected_title()), window, cx);
                self.record_usable_document(cx);
                reader_open_windows::record_soon(cx);
                if let Some(focus) = audio_focus {
                    focus.focus(window, cx);
                } else if !log && !reader_delimited::previewable(rel) {
                    self.focus_handle.focus(window, cx);
                }
                // A code view is read-only: Reader shortcuts keep working (#998).
                if reader_code_file::eligible(rel) {
                    self.focus_handle.focus(window, cx);
                }
                self.reopen_chosen_source(tree_had_focus, window, cx);
            }
            Err(error) => {
                diagnostic_error!("Cannot preview file {rel}: {error:#}");
                reader_toast::error(preview_error_text(&error), window, cx)
            }
        }
        cx.notify();
    }
    pub(crate) fn render_file_preview(
        &self,
        preview: &FilePreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Build the nested editor from this small dispatch frame; the read
        // viewers' builder temporaries live in their own frame (#2825).
        if self.pane.editing.is_some() {
            let header = self.render_file_header_viewport(window, cx);
            let source = self.render_source(window, cx);
            return file_edit_column(preview.code.is_some(), header, source);
        }
        self.render_file_viewer(preview, window, cx)
    }

    #[inline(never)]
    fn render_file_viewer(
        &self,
        preview: &FilePreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(virtual_log) = &preview.virtual_log {
            return v_flex()
                .size_full()
                .min_h_0()
                .child(self.render_file_header_viewport(window, cx))
                .child(div().flex_1().min_h_0().child(virtual_log.clone()))
                .into_any_element();
        }
        if let Some(audio) = &preview.audio {
            return v_flex()
                .id("reader-audio-preview")
                .key_context("ReaderFile")
                .size_full()
                .child(self.render_file_header_viewport(window, cx))
                .child(div().p_6().child(audio.clone()))
                .into_any_element();
        }
        if let Some(message) = &preview.unavailable {
            return v_flex()
                .id("reader-file-unavailable")
                .debug_selector(|| "reader-file-unavailable".into())
                .key_context("ReaderFile")
                .track_focus(&self.focus_handle)
                .size_full()
                .child(self.render_file_header_viewport(window, cx))
                .child(
                    div()
                        .px_6()
                        .py_4()
                        .text_color(cx.theme().muted_foreground)
                        .child(message.clone()),
                )
                .into_any_element();
        }
        // In Source mode `code` holds the JSON viewer and renders below.
        if let Some(har) = preview.har.as_ref().filter(|_| preview.code.is_none()) {
            return v_flex()
                .id("reader-har-preview")
                .key_context("ReaderFile")
                .track_focus(&self.focus_handle)
                .size_full()
                .min_h_0()
                .child(self.render_file_header_viewport(window, cx))
                .child(har.clone())
                .into_any_element();
        }
        if let Some(archive) = &preview.archive {
            return v_flex()
                .id("reader-archive-preview")
                .key_context("ReaderFile")
                .track_focus(&self.focus_handle)
                .size_full()
                .min_h_0()
                .child(self.render_file_header_viewport(window, cx))
                .child(archive.clone())
                .into_any_element();
        }
        if let Some(url) = &preview.url {
            return v_flex()
                .id("reader-url-preview")
                .key_context("ReaderFile")
                .track_focus(&self.focus_handle)
                .size_full()
                .min_h_0()
                .child(self.render_file_header_viewport(window, cx))
                .child(url.clone())
                .into_any_element();
        }
        if let Some(canvas) = &preview.canvas {
            return v_flex()
                .size_full()
                .min_h_0()
                .child(self.render_file_header_viewport(window, cx))
                .child(div().flex_1().min_h_0().child(canvas.clone()))
                .into_any_element();
        }
        if let Some(log) = &preview.log {
            return self.render_log_preview(log, window, cx);
        }
        if let Some(text) = &preview.text {
            return v_flex()
                .id("reader-file-preview")
                .key_context("ReaderFile")
                .track_focus(&self.focus_handle)
                .size_full()
                .child(self.render_file_header_viewport(window, cx))
                .child(text.clone())
                .into_any_element();
        }
        if let Some(code) = &preview.code {
            let content = if let Some(html) = &preview.html {
                reader_html::with_source_toggle(
                    html,
                    preview.visible_code(),
                    cx.listener(|reader, _, window, cx| {
                        if let Some(preview) = reader.pane.file_preview.as_mut() {
                            preview.html_source = !preview.html_source;
                            reader.pane.find_open = false;
                            reader.focus_handle.focus(window, cx);
                            cx.notify();
                        }
                    }),
                )
                .into_any_element()
            } else {
                code.clone().into_any_element()
            };
            return v_flex()
                .id("reader-file-preview")
                .key_context("ReaderFile")
                .track_focus(&self.focus_handle)
                .size_full()
                .child(self.render_file_header_viewport(window, cx))
                .child(content)
                .into_any_element();
        }
        if reader_media::is_video(&preview.path) {
            return v_flex()
                .size_full()
                .child(self.render_file_header_viewport(window, cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .px_6()
                        .pt_4()
                        .child(reader_media::video_file_card(
                            &self.vault_root,
                            &preview.path,
                            window,
                            cx,
                        )),
                )
                .into_any_element();
        }
        if okilum_core::excalidraw::is_drawing(&preview.rel) {
            return v_flex()
                .id("reader-drawing-preview")
                .size_full()
                .min_h_0()
                .key_context("ReaderFile")
                .track_focus(&self.focus_handle)
                .child(self.render_file_header_viewport(window, cx))
                .child(
                    div()
                        .id("reader-drawing-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(reader_drawing::render_file(
                            &self.vault_root,
                            &preview.path,
                            preview.drawing.as_ref().unwrap(),
                            window,
                            cx,
                        )),
                )
                .into_any_element();
        }
        if let Some(pdf) = &preview.pdf {
            return v_flex()
                .id("reader-pdf-preview")
                .key_context("ReaderFile ReaderPdf")
                .track_focus(&self.focus_handle)
                .on_action(
                    cx.listener(|this, _: &PdfZoomIn, _, cx| {
                        this.pdf_zoom(reader_pdf::Zoom::In, cx)
                    }),
                )
                .on_action(cx.listener(|this, _: &PdfZoomOut, _, cx| {
                    this.pdf_zoom(reader_pdf::Zoom::Out, cx)
                }))
                .on_action(cx.listener(|this, _: &PdfZoomFit, _, cx| {
                    this.pdf_zoom(reader_pdf::Zoom::Fit, cx)
                }))
                .size_full()
                .child(self.render_file_header_viewport(window, cx))
                .child(div().flex_1().min_h_0().w_full().child(pdf.clone()))
                .into_any_element();
        }
        #[cfg(any(target_os = "macos", all(test, unix)))]
        if let Some(thumbnail) = &preview.thumbnail {
            return v_flex()
                .id("reader-file-preview")
                .key_context("ReaderFile")
                .track_focus(&self.focus_handle)
                .size_full()
                .min_h_0()
                .child(self.render_file_header_viewport(window, cx))
                .child(
                    div()
                        .id("reader-thumbnail-scroll")
                        .flex_1()
                        .min_h_0()
                        .pt_3()
                        .overflow_y_scroll()
                        .child(
                            v_flex()
                                .flex_none()
                                .px_6()
                                .pb_6()
                                .gap_3()
                                .child(thumbnail.clone())
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(preview.details.clone()),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Quick Look preview · Space to open"),
                                ),
                        ),
                )
                .into_any_element();
        }
        let mut view = v_flex()
            .debug_selector(|| "reader-file-content".into())
            .flex_none()
            .px_6()
            .pb_6()
            .gap_3()
            .when(!preview.image, |view| {
                view.child(
                    v_flex()
                        .gap_1()
                        .child(Icon::new(IconName::File).size(px(48.)))
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(
                                    preview
                                        .path
                                        .extension()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("FILE")
                                        .to_uppercase(),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(preview.details.clone()),
            );
        if preview.image {
            view = view.children(file_image(preview, window, cx));
        }
        v_flex()
            .id("reader-file-preview")
            .key_context("ReaderFile")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
            .child(self.render_file_header_viewport(window, cx))
            .child(
                div()
                    .id("reader-file-scroll")
                    .flex_1()
                    .min_h_0()
                    .pt_3()
                    .overflow_y_scroll()
                    .child(view),
            )
            .into_any_element()
    }
}

#[inline(never)]
fn file_edit_column(code: bool, header: AnyElement, source: AnyElement) -> AnyElement {
    v_flex()
        .size_full()
        .min_h_0()
        .when(code, |view| view.key_context(reader_code_file::KEY_CONTEXT))
        .child(header)
        .child(source)
        .into_any_element()
}

/// HEIC uses a platform decoder off the UI thread; the temporary PNG is
/// derived data and never lives beside the user's files.
pub(crate) fn image_source(path: PathBuf) -> ImageSource {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    if is_heic(&path) {
        return ImageSource::Custom(Arc::new(move |window, cx| {
            window.use_asset::<heic::HeicImage>(&path, cx)
        }));
    }
    ImageSource::from(path)
}

fn is_heic(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("heic") || ext.eq_ignore_ascii_case("heif"))
}

const UNREADABLE_IMAGE: &str = "This image couldn’t be read.";

fn file_image(preview: &FilePreview, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    // The file viewer can explain the decoder error stored with this asset.
    // GPUI's generic image fallback does not receive the error.
    let source = match image_source(preview.path.clone()) {
        ImageSource::Custom(load) => match load(window, cx)? {
            Ok(image) => image.into(),
            Err(error) => {
                return Some(
                    div()
                        .debug_selector(|| "reader-image-unreadable".into())
                        .child(image_error_message(&error))
                        .into_any_element(),
                );
            }
        },
        source => source,
    };
    let image = super::reader_image::ReaderImage::new(source).with_error_message(UNREADABLE_IMAGE);
    Some(match &preview.image_cache {
        Some(cache) => image.with_cache(cache.clone()).into_any_element(),
        None => image.into_any_element(),
    })
}

fn image_error_message(error: &ImageCacheError) -> &'static str {
    match error {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        ImageCacheError::Other(error) => {
            heic::preview_error_message(error).unwrap_or(UNREADABLE_IMAGE)
        }
        _ => UNREADABLE_IMAGE,
    }
}

/// What a failed preview tells the reader: the authored reason, or plain
/// words for an OS error with no authored context. The chain goes to stderr.
pub(crate) fn preview_error_text(error: &anyhow::Error) -> String {
    use std::io::ErrorKind;
    // `downcast_ref` looks through context, so inspect only the outermost layer.
    let outermost = error.chain().next();
    let Some(io) = outermost.and_then(|e| e.downcast_ref::<std::io::Error>()) else {
        return format!("Cannot preview file: {error}");
    };
    match io.kind() {
        ErrorKind::NotFound => "This file no longer exists. It may have been moved or deleted.",
        ErrorKind::PermissionDenied => "Okilum doesn’t have permission to read this file.",
        _ => "This file couldn’t be opened.",
    }
    .into()
}

#[cfg(test)]
mod preview_error_tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn preview_failures_show_plain_words_without_os_errors() {
        use std::io::{Error as Io, ErrorKind};
        for (kind, expected) in [
            (ErrorKind::NotFound, "This file no longer exists"),
            (
                ErrorKind::PermissionDenied,
                "Okilum doesn’t have permission",
            ),
            (ErrorKind::Other, "This file couldn’t be opened."),
        ] {
            let raw = anyhow::Error::from(Io::new(kind, "No such file or directory (os error 2)"));
            let text = preview_error_text(&raw);
            assert!(text.starts_with(expected), "{text}");
            assert!(!text.contains("os error"), "{text}");
            // Positive control: stderr keeps the OS detail.
            assert!(format!("{raw:#}").contains("os error 2"));
        }
        let authored = anyhow::anyhow!("Choose a file to preview");
        assert_eq!(
            preview_error_text(&authored),
            "Cannot preview file: Choose a file to preview"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn issue2984_heic_and_heif_open_the_image_viewer_and_embed_decoder() {
        let directory = tempfile::tempdir().unwrap();
        for name in ["photo.heic", "photo.HEIF"] {
            let path = directory.path().join(name);
            std::fs::write(&path, b"dispatch checks only; not decoded here").unwrap();
            let preview = FilePreview::load(directory.path(), name).unwrap();
            assert!(preview.image, "HEIC must open the existing image viewer");
            assert!(matches!(image_source(path), ImageSource::Custom(_)));
        }
        let unknown = anyhow::anyhow!("decoder failed").into();
        assert_eq!(
            image_error_message(&unknown),
            "This image couldn’t be read."
        );
        assert!(matches!(
            image_source(directory.path().join("ordinary.png")),
            ImageSource::Resource(_)
        ));
    }

    /// #1391: on Windows the checked path is verbatim (`\\?\C:\…`); «Copy absolute
    /// path» must copy the plain form, which still names the same file.
    #[test]
    fn copy_absolute_path_is_the_plain_path_of_the_file() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Notes");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("a.md"), "# A\n").unwrap();
        let path = checked_path(&root, "sub/a.md").unwrap();
        let copied = copied_text(FileAction::Absolute, "sub/a.md", &path).unwrap();
        assert!(!copied.starts_with(r"\\?\"), "{copied}");
        let pasted = Path::new(&copied);
        assert!(pasted.is_absolute() && pasted.is_file(), "{copied}");
        assert_eq!(pasted.canonicalize().unwrap(), path);
        #[cfg(windows)]
        {
            // Positive control: the canonical path this used to copy is verbatim.
            assert!(
                path.to_str().unwrap().starts_with(r"\\?\"),
                "{}",
                path.display()
            );
            assert!(copied.as_bytes()[1] == b':', "{copied}");
        }
        #[cfg(not(windows))]
        assert_eq!(copied, path.to_string_lossy());
    }

    #[gpui::test]
    fn json_files_show_pretty_or_raw_without_touching_the_file(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Note\n").unwrap();
        let raw = r#"{"key":"ABC-1","fields":{"labels":["a","b"],"empty":{}}}"#;
        std::fs::write(root.join("ticket.json"), raw).unwrap();
        std::fs::write(root.join("broken.json"), "{\n  \"a\": 1,\n}").unwrap();
        std::fs::write(root.join("tool.py"), "print(1)\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("note.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let shown = |visual: &mut VisualTestContext| {
            reader.update_in(visual, |r, _, cx| {
                r.code_view_input(cx)
                    .expect("code view loaded")
                    .read(cx)
                    .value()
                    .to_string()
            })
        };
        let open = |visual: &mut VisualTestContext, rel: &'static str| {
            reader.update_in(visual, |r, window, cx| r.preview_file(rel, window, cx));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };

        // Pretty by default: indented, keys in file order.
        open(visual, "ticket.json");
        let pretty = okilum_core::json_view::pretty(raw).unwrap();
        assert_eq!(shown(visual), pretty);
        assert!(shown(visual).starts_with("{\n  \"key\": \"ABC-1\",\n  \"fields\": {"));
        // Raw shows the original line.
        let raw_button = reader_viewer_chrome::tests::measured_bounds(visual, "code-view-raw")
            .expect("Raw button");
        visual.simulate_click(raw_button.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(shown(visual), raw);
        let pretty_button =
            reader_viewer_chrome::tests::measured_bounds(visual, "code-view-formatted")
                .expect("Pretty button");
        visual.simulate_click(pretty_button.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(shown(visual), pretty);
        // Viewing never writes.
        assert_eq!(
            std::fs::read_to_string(root.join("ticket.json")).unwrap(),
            raw
        );

        // Invalid JSON stays raw and says where.
        open(visual, "broken.json");
        assert_eq!(shown(visual), "{\n  \"a\": 1,\n}");
        assert!(visual.debug_bounds("code-status").is_some());

        // Positive control: other code files get no Pretty/Raw switch.
        open(visual, "tool.py");
        assert_eq!(shown(visual), "print(1)\n");
        assert!(visual.debug_bounds("code-view-raw").is_none());
    }

    #[gpui::test]
    fn code_file_view_is_read_only_finds_and_edits_within_the_cap(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Note\n").unwrap();
        let code = "import os\n\ndef main() -> None:\n    print(os.getcwd())\n";
        std::fs::write(root.join("tool.py"), code).unwrap();
        let big = vec![b' '; reader_code_file::MAX_BYTES as usize + 1];
        std::fs::write(root.join("big.json"), big).unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("note.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.preview_file("tool.py", window, cx)
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            let input = r.code_view_input(cx).expect("code view loaded");
            assert_eq!(input.read(cx).value().as_ref(), code);
            assert!(!input.read(cx).is_editable(), "the code view is read-only");
            assert!(!input.read(cx).search_session().open);
            // The read-only file uses the shared header field, never a toolkit strip.
            r.open_find(window, cx);
            let find = r.viewer_chrome(cx).find.unwrap();
            assert!(find.input.focus_handle(cx).is_focused(window));
            assert!(!input.read(cx).search_session().open);
            assert!(r.code_file_editable(cx));
            r.toggle_source(window, cx);
            let editor = r
                .pane
                .editing
                .as_ref()
                .expect("Edit opens the file")
                .test_input();
            assert_eq!(editor.read(cx).value().as_ref(), code);
            assert!(editor.read(cx).is_editable());
        });
        reader.update_in(visual, |r, window, cx| {
            r.toggle_source(window, cx);
            r.preview_file("big.json", window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert!(
                r.code_view_input(cx).is_none(),
                "over the cap: a note, no editor"
            );
            assert!(!r.code_file_editable(cx));
            r.toggle_source(window, cx);
            assert!(r.pane.editing.is_none(), "Edit stays off over the cap");
        });
    }

    #[gpui::test]
    fn delimited_attachment_edit_saves_only_changed_bytes_and_conflicts_keep_drafts(
        cx: &mut TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let state = fixture.path().join("state");
        std::fs::create_dir(&root).unwrap();
        let note = "# Unrelated Markdown\n";
        std::fs::write(root.join("note.md"), note).unwrap();
        let source =
            "\u{feff}name,value\r\n\"שלום, world\",\"original\"\r\n\"line\r\nnext\",123\r\n";
        for name in ["sheet.csv", "sheet.tsv", "sheet.txt"] {
            std::fs::write(root.join(name), source).unwrap();
        }
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("note.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(state.clone()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        for name in ["sheet.csv", "sheet.tsv", "sheet.txt"] {
            reader.update_in(visual, |r, window, cx| r.preview_file(name, window, cx));
            // TXT now uses CodePreview's bounded asynchronous read. Chosen Edit
            // must resume once those bytes load, independently of AST indexing.
            visual.run_until_parked();
            reader.update_in(visual, |r, window, cx| {
                // The previous file was left in Edit; that chosen mode carries
                // to the next editable file (GitHub #6).
                assert_eq!(r.pane.editing.is_some(), name != "sheet.csv");
                if r.pane.editing.is_none() {
                    r.toggle_source(window, cx);
                }
                let input = r.pane.editing.as_ref().unwrap().test_input();
                assert_eq!(input.read(cx).value().as_ref(), source);
                let start = source.find("original").unwrap();
                input.update(cx, |s, cx| s.set_selected_range(start..start + 8, cx));
            });
            visual.simulate_input("changed");
            visual.run_until_parked();
            let changed = source.replacen("original", "changed", 1);
            reader.update_in(visual, |r, window, cx| {
                assert!(r.save_source(cx));
                r.toggle_source(window, cx);
                assert!(r.pane.editing.is_none());
            });
            visual.run_until_parked();
            assert_eq!(std::fs::read(root.join(name)).unwrap(), changed.as_bytes());
            assert_eq!(
                std::fs::read(root.join("note.md")).unwrap(),
                note.as_bytes()
            );
            reader.update_in(visual, |r, window, cx| {
                if reader_delimited::eligible(name) {
                    assert!(r
                        .pane
                        .file_preview
                        .as_ref()
                        .unwrap()
                        .code
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .table_view()
                        .is_some());
                }
                r.toggle_source(window, cx);
                r.toggle_live_preview(window, cx);
                assert!(!r.source_live_preview());
                r.open_find(window, cx);
                let field = r
                    .file_editor_find_target(cx)
                    .expect("file Edit header Find");
                assert!(field.input.focus_handle(cx).is_focused(window));
                let source = r.pane.editing.as_ref().unwrap().test_input().read(cx);
                assert!(
                    !source.search_session().open,
                    "the old toolkit strip stays closed"
                );
            });
            visual.simulate_input("changed");
            visual.run_until_parked();
            visual
                .executor()
                .advance_clock(std::time::Duration::from_millis(70));
            visual.run_until_parked();
            reader.update_in(visual, |r, window, cx| {
                assert_eq!(
                    r.file_editor_find_target(cx).unwrap().count.as_deref(),
                    Some("1 of 1")
                );
                let source = r.pane.editing.as_ref().unwrap().test_input().read(cx);
                assert!(
                    source.search_session().external_presentation && !source.search_session().open
                );
                assert_eq!(
                    r.pane
                        .editing
                        .as_ref()
                        .unwrap()
                        .test_input()
                        .read(cx)
                        .value()
                        .as_ref(),
                    changed,
                    "typing the Find query never edits the file buffer"
                );
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .set_value("recoverable local draft", window, cx);
            });
            visual.run_until_parked();
            std::fs::write(root.join(name), "external change").unwrap();
            reader.update_in(visual, |r, window, cx| {
                assert!(!r.save_source(cx));
                r.preview_file("note.md", window, cx);
                assert_eq!(
                    r.selected_file(),
                    name,
                    "navigation cannot discard a conflicted draft"
                );
                assert_eq!(
                    r.pane
                        .editing
                        .as_ref()
                        .unwrap()
                        .test_input()
                        .read(cx)
                        .value()
                        .as_ref(),
                    "recoverable local draft"
                );
            });
            assert_eq!(
                std::fs::read_to_string(root.join(name)).unwrap(),
                "external change"
            );
            // Release the editor's real writer lock before simulating restart.
            reader.update(visual, |r, _| r.pane.editing = None);
            let store = okilum_core::file_editor::FileEditor::open(
                &root.join(name),
                &state.join("editor-drafts"),
            )
            .unwrap();
            assert_eq!(store.text(), "recoverable local draft");
            assert!(store.dirty());
            drop(store);
            reader.update_in(visual, |r, window, cx| {
                r.preview_file("note.md", window, cx);
            });
        }
        assert_eq!(std::fs::read_to_string(root.join("note.md")).unwrap(), note);
    }

    fn clipboard_text(visual: &mut VisualTestContext) -> Option<String> {
        visual.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    fn set_clipboard(visual: &mut VisualTestContext, text: &str) {
        let item = ClipboardItem::new_string(text.to_owned());
        visual.update(|_, cx| cx.write_to_clipboard(item));
    }

    /// #1733: «Copy vault path» in a sidebar row menu copies that row, so it must
    /// not show the global shortcut, which copies the open note instead.
    #[gpui::test]
    fn row_copy_vault_path_copies_the_row_and_shows_no_open_note_shortcut(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let open = "Открытая заметка A.md";
        let row = "Папка с пробелами/Заметка B ✓.md";
        let (open_text, row_text) = ("# A\n", "# B — строка\n");
        std::fs::create_dir_all(root.join("Папка с пробелами")).unwrap();
        std::fs::write(root.join(open), open_text).unwrap();
        std::fs::write(root.join(row), row_text).unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some(open.into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert_eq!(r.selected_file(), open));

        // The global shortcut exists, so a bound item would advertise it.
        visual.update(|_, cx| {
            let keymap = cx.key_bindings();
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&CopyVaultPath)
                    .next()
                    .is_some(),
                "Copy vault path keeps its global shortcut"
            );
        });
        let items = row_items(&root, row, LinkScope::Vault);
        let bound = |label: &str| {
            items.iter().find_map(|item| match item {
                PopupMenuItem::Item {
                    label: shown,
                    action,
                    handler,
                    ..
                } if shown.as_ref() == label => {
                    assert!(handler.is_some(), "{label} acts on the row");
                    Some(action.as_ref().map(|a| a.name()))
                }
                _ => None,
            })
        };
        assert_eq!(
            bound("Copy vault path"),
            Some(None),
            "the row item shows no shortcut"
        );
        // Positive control: the inspection sees an item's bound action.
        assert_eq!(bound(Os::CURRENT.reveal()), Some(Some(RevealFile.name())));
        assert_eq!(
            bound(TERMINAL_LABEL),
            Some(Some(project_terminal::OpenInTerminal.name())),
            "#2837: the row offers its folder in the terminal with the shortcut hint"
        );

        // Choose «Copy vault path» in the production sidebar row menu for B.
        set_clipboard(visual, "clipboard sentinel");
        assert_eq!(
            clipboard_text(visual).as_deref(),
            Some("clipboard sentinel")
        );
        let popup = visual.update(|window, cx| {
            let reader = reader.clone();
            PopupMenu::build(window, cx, move |menu, window, cx| {
                super::super::reader_item_menu(menu, &reader, row.into(), window, cx)
            })
        });
        reader.update_in(visual, |r, window, cx| {
            popup.focus_handle(cx).focus(window, cx);
            r.file_menu = Some((popup.clone(), point(px(40.), px(40.))));
            cx.notify();
        });
        visual.run_until_parked();
        // «Open in ▸» comes first when an editor is installed; then Reveal,
        // Open in terminal, Copy absolute path and Copy vault path.
        let before = usize::from(!super::super::open_in::editors().is_empty());
        let downs = vec!["down"; before + 4].join(" ");
        visual.simulate_keystrokes(&format!("{downs} enter"));
        visual.run_until_parked();
        assert_eq!(clipboard_text(visual).as_deref(), Some(row));
        reader.read_with(visual, |r, _| assert_eq!(r.selected_file(), open));

        // #1414: «Copy Okilum link» in the same production row menu. Building
        // and showing the menu writes nothing; the Copy creates the identity.
        let metadata = root.join(".okilum");
        let popup = visual.update(|window, cx| {
            let reader = reader.clone();
            PopupMenu::build(window, cx, move |menu, window, cx| {
                super::super::reader_item_menu(menu, &reader, row.into(), window, cx)
            })
        });
        reader.update_in(visual, |r, window, cx| {
            popup.focus_handle(cx).focus(window, cx);
            r.file_menu = Some((popup.clone(), point(px(40.), px(40.))));
            cx.notify();
        });
        visual.run_until_parked();
        assert!(!metadata.exists(), "an open menu writes nothing");
        // Then Copy wikilink and Copy Okilum link.
        let downs = vec!["down"; before + 6].join(" ");
        visual.simulate_keystrokes(&format!("{downs} enter"));
        visual.run_until_parked();
        let link = clipboard_text(visual).unwrap();
        let id = okilum_core::vault_link_identity::read(&root)
            .unwrap()
            .expect("the Copy created the identity");
        assert_eq!(
            okilum_core::deep_link::parse(&link).unwrap().address,
            okilum_core::deep_link::Address::VaultId {
                id,
                vault: "vault".into(),
                path: row.into(),
            },
            "{link}"
        );

        // The global shortcut still copies the open note.
        reader.update_in(visual, |r, window, cx| {
            r.file_menu = None;
            window.focus(&r.focus_handle, cx);
        });
        set_clipboard(visual, "clipboard sentinel");
        visual.simulate_keystrokes("alt-cmd-c");
        visual.run_until_parked();
        assert_eq!(clipboard_text(visual).as_deref(), Some(open));

        assert_eq!(std::fs::read_to_string(root.join(open)).unwrap(), open_text);
        assert_eq!(std::fs::read_to_string(root.join(row)).unwrap(), row_text);
    }

    #[path = "terminal_tests.rs"]
    mod terminal_tests;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("okilum-files-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(path.join("vault")).unwrap();
            std::fs::write(path.join("vault/start.md"), "# Original note").unwrap();
            std::fs::write(path.join("vault/diagram.svg"), r#"<svg xmlns="http://www.w3.org/2000/svg" width="2600" height="862"><rect width="2600" height="862" fill="red"/></svg>"#).unwrap();
            std::fs::write(path.join("vault/report.pdf"), b"%PDF-fixture").unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn metadata_and_paths_do_not_modify_files() {
        let fixture = Fixture::new();
        let root = fixture.0.join("vault");
        let svg = FilePreview::load(&root, "diagram.svg").unwrap();
        assert!(svg.image);
        assert!(svg.details.contains("SVG"));
        let pdf = FilePreview::load(&root, "report.pdf").unwrap();
        assert!(!pdf.image);
        assert!(pdf.details.contains("12 bytes"));
        assert!(FilePreview::load(&root, "missing.svg").is_err());
        assert!(checked_path(&root, "../").is_err());
        assert_eq!(
            std::fs::read(root.join("report.pdf")).unwrap(),
            b"%PDF-fixture"
        );
    }

    #[gpui::test]
    fn file_selection_stays_in_reader_and_copy_targets_the_file(cx: &mut TestAppContext) {
        let fixture = Fixture::new();
        let root = fixture.0.join("vault");
        // A PDF selection starts the viewer's real worker thread.
        cx.executor().allow_parking();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            cx.set_global(reader_history::TestSessionDirectory(
                fixture.0.join("state"),
            ));
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        index_dir: Some(fixture.0.join("index")),
                        panel_settings_override: Some(fixture.0.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        let drawing_source =
            include_str!("../../okilum-core/tests/fixtures/excalidraw/elements.excalidraw.md");
        let literal = "# This is plain text\n[[No automatic navigation]]\n";
        for path in ["plain.txt", "plain.log", "plain.csv"] {
            std::fs::write(root.join(path), literal).unwrap();
        }
        for path in [
            "Схема.excalidraw.md",
            "Board.excalidraw",
            "Board.EXCALIDRAW.MD",
        ] {
            std::fs::write(root.join(path), drawing_source).unwrap();
        }
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            reader.preview_file("diagram.svg", window, cx);
            assert_eq!(reader.selected_file(), "diagram.svg");
            assert!(reader.pane.file_preview.as_ref().unwrap().image);
            reader.toggle_source(window, cx);
            assert!(reader.pane.editing.is_none());
            reader.file_action(FileAction::Relative, window, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                "diagram.svg"
            );
            reader.file_action(FileAction::Wiki, window, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                "[[diagram.svg|diagram]]"
            );
            // #1049, #1414: the external link names the vault by its folder
            // and by the identity the Copy created.
            reader.copy_document_link(window, cx);
            let link = cx.read_from_clipboard().unwrap().text().unwrap();
            assert!(
                link.starts_with("okilum://v/vault/diagram.svg?vault_id="),
                "{link}"
            );
            let parsed = okilum_core::deep_link::parse(&link).unwrap();
            assert_eq!(
                okilum_core::deep_link::resolve(
                    &parsed,
                    std::slice::from_ref(&reader.vault_root),
                    &|path| { path.is_file() }
                ),
                okilum_core::deep_link::Resolution::Open {
                    root: reader.vault_root.clone(),
                    rel: "diagram.svg".into(),
                    position: Default::default(),
                },
                "the copied link opens this file"
            );
            reader.preview_file("report.pdf", window, cx);
            assert!(!reader.pane.file_preview.as_ref().unwrap().image);
            assert!(reader.pdf_viewer().is_some(), "a PDF opens inline");
            assert_eq!(reader.pane.navigation.history.last().unwrap(), "report.pdf");
            reader.preview_file("plain.txt", window, cx);
            assert_eq!(reader.selected_file(), "plain.txt");
            assert!(reader.pane.file_preview.as_ref().unwrap().code.is_some());
            reader.file_action(FileAction::Relative, window, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                "plain.txt"
            );
            assert!(!reader.single_file, "vault-mode positive control");
            reader.preview_file("plain.csv", window, cx);
            let preview = reader.pane.file_preview.as_ref().unwrap();
            assert!(preview
                .code
                .as_ref()
                .unwrap()
                .read(cx)
                .table_view()
                .is_some());
            assert!(preview.text.is_none());
            assert!(
                preview.log.is_none(),
                "CSV attachments use the read-only table preview"
            );
            assert_eq!(reader.selected_file(), "plain.csv");
            assert_eq!(
                std::fs::read_to_string(root.join("plain.csv")).unwrap(),
                literal
            );
            reader.preview_file("plain.log", window, cx);
            let preview = reader.pane.file_preview.as_ref().unwrap();
            assert!(
                preview.log.is_some(),
                "vault logs use the structured viewer"
            );
            assert!(preview.text.is_none());
            for (path, name) in [
                ("Схема.excalidraw.md", "Схема"),
                ("Board.excalidraw", "Board"),
                ("Board.EXCALIDRAW.MD", "Board"),
            ] {
                reader.preview_file(path, window, cx);
                assert_eq!(reader.selected_title(), name);
                assert_eq!(reader.note_label(path), name);
                assert_eq!(reader.selected_file(), path);
                assert_eq!(reader.pane.navigation.history.last().unwrap(), path);
                reader.file_action(FileAction::Relative, window, cx);
                assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), path);
                assert_eq!(
                    std::fs::read_to_string(root.join(path)).unwrap(),
                    drawing_source
                );
            }
        });
        // The title assertions above deliberately select drawings. Restore the
        // PDF before testing its real keyboard focus and zoom handlers.
        reader.update_in(visual, |reader, window, cx| {
            reader.preview_file("report.pdf", window, cx);
            assert!(reader.pdf_viewer().is_some(), "restore PDF for zoom checks");
        });
        // Zoom keys reach the viewer through the Reader's PDF key context.
        visual.run_until_parked();
        let zoom = |visual: &mut VisualTestContext| {
            reader.read_with(visual, |reader, cx| {
                reader.pdf_viewer().unwrap().read(cx).zoom_step()
            })
        };
        let fit = zoom(visual);
        let note_zoom = visual.update(|_, cx| reader_ui_state::text_zoom(cx));
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-="
        } else {
            "ctrl-="
        });
        assert_eq!(zoom(visual), fit + 1);
        visual.update(|_, cx| {
            assert_eq!(
                reader_ui_state::text_zoom(cx),
                note_zoom,
                "PDF zoom never changes note text zoom"
            )
        });
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-0"
        } else {
            "ctrl-0"
        });
        assert_eq!(zoom(visual), fit);
        reader.update_in(visual, |reader, window, cx| {
            reader.preview_file("diagram.svg", window, cx);
            assert!(reader.pdf_viewer().is_none());
        });
        assert_eq!(visual.opened_url(), None);
        assert_eq!(
            std::fs::read_to_string(root.join("plain.txt")).unwrap(),
            literal
        );
        assert_eq!(
            std::fs::read_to_string(root.join("start.md")).unwrap(),
            "# Original note"
        );
    }
}
