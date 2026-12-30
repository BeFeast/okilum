//! Explicit attachment previews and file actions; no external app opens on selection.
use super::*;
use crate::platform::labels::Os;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use okilum_shell_platform::heic;
mod json_associations;
mod live;
#[path = "reader_single_folder_watch.rs"]
mod single_folder_watch;
#[cfg(all(feature = "reader-test-support", not(test)))]
pub use single_folder_watch::{read_selected_source, Selection};
#[cfg(all(test, target_os = "macos"))]
mod sips_reference;

pub(crate) use okilum_shell_viewers::reader_files::{
    checked_path, copied_text, copy_link, direct_image_source as image_source, image_error_message,
    preview_error_text, FileAction, LinkScope, TERMINAL_LABEL, UNREADABLE_IMAGE,
};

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
                // A shortcut can name a program: never hand it to the shell (#4164).
                anyhow::ensure!(
                    !okilum_core::shell_link::is_shell_link(&path),
                    "Okilum doesn\u{2019}t launch Windows shortcuts. Use {} to see the target.",
                    crate::platform::labels::Os::CURRENT.reveal()
                );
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
pub(crate) fn row_items(root: &Path, rel: &str, scope: LinkScope) -> Vec<PopupMenuItem> {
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
    #[cfg(any(
        target_os = "macos",
        all(any(test, feature = "reader-test-support"), unix)
    ))]
    pub thumbnail: Option<Entity<reader_thumbnail::Thumbnail>>,
    /// The log view, for a log opened in the quick viewer (#602).
    pub log: Option<Entity<reader_log::LogView>>,
    /// A saved virtual log definition, using the same source UI as Logs.
    pub virtual_log: Option<Entity<reader_log::virtual_sources::Panel>>,
    /// Rich preview card for `.url` Internet Shortcut files (#3288).
    pub url: Option<Entity<reader_url::UrlPreview>>,
    /// Windows `.lnk` shortcut: target card, Markdown target read-only (#4164).
    pub shortcut: Option<Entity<reader_shortcut::ShortcutPreview>>,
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
            #[cfg(any(
                target_os = "macos",
                all(any(test, feature = "reader-test-support"), unix)
            ))]
            thumbnail: None,
            pdf: None,
            log: None,
            virtual_log: None,
            url: None,
            shortcut: None,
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
        cx.subscribe_in(
            &popup,
            window,
            |this, popup, _: &DismissEvent, window, cx| {
                this.file_menu = None;
                // The closed menu must not keep the focus: Find and Search would
                // stop answering their keys (#4296).
                if popup.focus_handle(cx).contains_focused(window, cx)
                    || window.focused(cx).is_none()
                {
                    this.restore_document_focus(window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        popup.focus_handle(cx).focus(window, cx);
        // Also stops a card still waiting for its hover delay (#4296).
        self.clear_hover(cx);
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
                            reader_context_menu::copy_link_target(
                                address,
                                &address_root,
                                scope,
                                window,
                                cx,
                            );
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
        cx.subscribe_in(
            &popup,
            window,
            |this, popup, _: &DismissEvent, window, cx| {
                this.file_menu = None;
                // The closed menu must not keep the focus: Find and Search would
                // stop answering their keys (#4296).
                if popup.focus_handle(cx).contains_focused(window, cx)
                    || window.focused(cx).is_none()
                {
                    this.restore_document_focus(window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        popup.focus_handle(cx).focus(window, cx);
        // Also stops a card still waiting for its hover delay (#4296).
        self.clear_hover(cx);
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
            self.ask_leaving_deleted_note_for(
                rel,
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
                } else if reader_shortcut::eligible(rel) {
                    let path = preview.path.clone();
                    let details = preview.details.clone();
                    let reveal: reader_shortcut::RevealFn = Rc::new(reveal);
                    preview.shortcut = Some(cx.new(|cx| {
                        reader_shortcut::ShortcutPreview::new(path, details, reveal, cx)
                    }));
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
                    && preview.shortcut.is_none()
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
                // The link under the pointer goes away with the note, so its
                // hover card gets no leave event (#4171).
                self.clear_hover(cx);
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
                if self.shared_session.is_some() {
                    self.window_opened(Some(rel), cx);
                }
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
                self.window_opened(None, cx);
                // A window that opens on this file has no root for a toast yet.
                let text = preview_error_text(&error);
                window.defer(cx, move |window, cx| reader_toast::error(text, window, cx));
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
            return okilum_shell_viewers::file_preview_ui::file_edit_column(
                preview.code.is_some(),
                header,
                source,
            );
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
        use okilum_shell_viewers::file_preview_ui::{
            FilePreviewFallback, FilePreviewProps, PdfZoomHandlers,
        };
        if let Some(log) = &preview.log {
            return self.render_log_preview(log, window, cx);
        }
        let header = self.render_file_header_viewport(window, cx);
        let code = preview.code.as_ref().map(|code| {
            if let Some(html) = &preview.html {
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
            }
        });
        let video = reader_media::is_video(&preview.path).then(|| {
            reader_media::video_file_card(&self.vault_root, &preview.path, window, cx)
                .into_any_element()
        });
        let drawing_scroll = okilum_core::excalidraw::is_drawing(&preview.rel).then(|| {
            reader_drawing::render_file(
                &self.vault_root,
                &preview.path,
                preview.drawing.as_ref().unwrap(),
                window,
                cx,
            )
            .into_any_element()
        });
        let pdf = preview.pdf.clone().map(|pdf| {
            let weak = cx.weak_entity();
            (
                pdf.into_any_element(),
                PdfZoomHandlers {
                    zoom_in: std::rc::Rc::new(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| this.pdf_zoom(reader_pdf::Zoom::In, cx));
                    }),
                    zoom_out: std::rc::Rc::new({
                        let weak = cx.weak_entity();
                        move |_, cx| {
                            let _ = weak
                                .update(cx, |this, cx| this.pdf_zoom(reader_pdf::Zoom::Out, cx));
                        }
                    }),
                    zoom_fit: std::rc::Rc::new({
                        let weak = cx.weak_entity();
                        move |_, cx| {
                            let _ = weak
                                .update(cx, |this, cx| this.pdf_zoom(reader_pdf::Zoom::Fit, cx));
                        }
                    }),
                },
            )
        });
        #[cfg(any(
            target_os = "macos",
            all(any(test, feature = "reader-test-support"), unix)
        ))]
        let thumbnail_scroll = preview.thumbnail.clone().map(|thumbnail| {
            (
                thumbnail.into_any_element(),
                SharedString::from(preview.details.clone()),
            )
        });
        #[cfg(not(any(
            target_os = "macos",
            all(any(test, feature = "reader-test-support"), unix)
        )))]
        let thumbnail_scroll = None;
        let typed = preview.virtual_log.is_some()
            || preview.audio.is_some()
            || preview.unavailable.is_some()
            || preview.har.as_ref().is_some_and(|_| preview.code.is_none())
            || preview.archive.is_some()
            || preview.url.is_some()
            || preview.shortcut.is_some()
            || preview.canvas.is_some()
            || preview.text.is_some()
            || code.is_some()
            || video.is_some()
            || drawing_scroll.is_some()
            || pdf.is_some()
            || thumbnail_scroll.is_some();
        let fallback = (!typed).then(|| FilePreviewFallback {
            image: preview.image,
            details: SharedString::from(preview.details.clone()),
            extension_label: preview
                .path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("FILE")
                .to_uppercase()
                .into(),
            image_content: preview
                .image
                .then(|| file_image(preview, window, cx))
                .flatten(),
        });
        okilum_shell_viewers::file_preview_ui::render_file_preview(
            FilePreviewProps {
                header,
                virtual_log: preview
                    .virtual_log
                    .as_ref()
                    .map(|view| view.clone().into_any_element()),
                audio: preview
                    .audio
                    .as_ref()
                    .map(|view| view.clone().into_any_element()),
                unavailable: preview
                    .unavailable
                    .as_ref()
                    .map(|message| SharedString::from(message.clone())),
                har: preview
                    .har
                    .as_ref()
                    .filter(|_| preview.code.is_none())
                    .map(|view| view.clone().into_any_element()),
                archive: preview
                    .archive
                    .as_ref()
                    .map(|view| view.clone().into_any_element()),
                // A shortcut card uses the same scrolling card layout as `.url`.
                url: preview
                    .url
                    .as_ref()
                    .map(|view| view.clone().into_any_element())
                    .or_else(|| {
                        preview
                            .shortcut
                            .as_ref()
                            .map(|view| view.clone().into_any_element())
                    }),
                canvas: preview
                    .canvas
                    .as_ref()
                    .map(|view| view.clone().into_any_element()),
                text: preview
                    .text
                    .as_ref()
                    .map(|view| view.clone().into_any_element()),
                code,
                video,
                drawing_scroll,
                pdf,
                thumbnail_scroll,
                fallback,
            },
            &self.focus_handle,
            cx,
        )
    }
}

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

#[cfg(all(feature = "reader-test-support", not(test)))]
impl FilePreview {
    pub(crate) fn has_subscription(&self) -> bool {
        self._live.is_some()
    }
    pub(crate) fn live_identity(&self) -> std::sync::Weak<()> {
        Arc::downgrade(&self.live_identity)
    }
}
