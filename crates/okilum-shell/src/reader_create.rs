//! Inline, create-only Reader actions (#466).
use super::*;

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
use gpui_component::{notification::Notification, WindowExt};
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;

pub(super) struct CreatedUndo {
    pub root: PathBuf,
    pub relative: String,
    pub(super) source: Option<String>,
    #[cfg(unix)]
    pub(super) identity: (u64, u64),
    #[cfg(windows)]
    pub(super) identity: okilum_core::windows_files::Identity,
    #[cfg(any(test, feature = "reader-test-support"))]
    pointer_clicks: std::sync::atomic::AtomicUsize,
}

impl CreatedUndo {
    fn capture(root: &Path, relative: &str, source: Option<String>) -> anyhow::Result<Self> {
        let root = root.canonicalize()?;
        #[cfg(unix)]
        let metadata = std::fs::symlink_metadata(root.join(relative))?;
        #[cfg(unix)]
        let identity = (metadata.dev(), metadata.ino());
        #[cfg(windows)]
        let identity = okilum_core::windows_files::checked_identity(&root.join(relative))?;
        let item = Self {
            root,
            relative: relative.into(),
            source,
            identity,
            #[cfg(any(test, feature = "reader-test-support"))]
            pointer_clicks: Default::default(),
        };
        item.verify()?;
        Ok(item)
    }

    pub(super) fn verify(&self) -> anyhow::Result<()> {
        let path = self.root.join(&self.relative);
        let metadata = std::fs::symlink_metadata(&path)?;
        #[cfg(unix)]
        let identity = (metadata.dev(), metadata.ino());
        #[cfg(windows)]
        let identity = okilum_core::windows_files::checked_identity(&path)?;
        anyhow::ensure!(
            identity == self.identity && !metadata.file_type().is_symlink(),
            "This item was replaced; it was kept"
        );
        if let Some(source) = &self.source {
            anyhow::ensure!(metadata.is_file(), "This item changed; it was kept");
            let mut bytes = Vec::new();
            std::fs::File::open(path)?
                .take(source.len() as u64 + 1)
                .read_to_end(&mut bytes)?;
            anyhow::ensure!(
                bytes == source.as_bytes(),
                "This note changed after creation; it was kept"
            );
        } else {
            anyhow::ensure!(metadata.is_dir(), "This item changed; it was kept");
            anyhow::ensure!(
                std::fs::read_dir(path)?.next().is_none(),
                "This folder is no longer empty; it was kept"
            );
        }
        Ok(())
    }
}
/// How long the «Created …» toast stays; its Undo keeps it from hiding.
const CREATION_TOAST_LIFETIME: std::time::Duration = std::time::Duration::from_secs(6);

struct CreationToast;

pub(super) struct Creation {
    pub(super) root: PathBuf,
    pub folder: String,
    pub directory: bool,
    pub input: Entity<InputState>,
    pub error: Option<String>,
    pub templates: Option<okilum_core::note_templates::Catalog>,
    pub selected_template: Option<String>,
    /// The tree selection before the row opened; Cancel puts it back.
    previous_cursor: Option<String>,
    _subscription: Subscription,
}

impl Reader {
    pub(super) fn invalidate_creation_undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.creation_undo = None;
        window.remove_notification::<CreationToast>(cx);
    }

    fn announce_creation(
        &mut self,
        relative: &str,
        source: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = if source.is_some() {
            reader_move::display_name(relative)
        } else {
            Path::new(relative)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        let Ok(item) = CreatedUndo::capture(&self.vault_root, relative, source) else {
            self.invalidate_creation_undo(window, cx);
            reader_toast::transient(format!("Created {title} — Undo unavailable"), window, cx);
            return;
        };
        let item = Arc::new(item);
        self.creation_undo = Some(item.clone());
        let reader = cx.weak_entity();
        let announced = item.clone();
        // The Undo button keeps the toast from hiding on its own; it goes
        // after a while, and Ctrl+Z still undoes (#1354).
        let expiring = Arc::downgrade(&item);
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(CREATION_TOAST_LIFETIME)
                .await;
            let _ = handle.update(cx, |_, window, cx| {
                let current = this
                    .upgrade()
                    .and_then(|this| this.read(cx).creation_undo.clone());
                if current.is_some_and(|c| expiring.upgrade().is_some_and(|e| Arc::ptr_eq(&c, &e)))
                {
                    window.remove_notification::<CreationToast>(cx);
                }
            });
        })
        .detach();
        window.push_notification(
            Notification::new()
                .id::<CreationToast>()
                .message(format!("Created {title}"))
                .placement(Anchor::BottomRight)
                .py_2()
                .autohide(false)
                .action(move |_, _, cx| {
                    let reader = reader.clone();
                    let announced = announced.clone();
                    reader_icon_button(
                        "undo-create",
                        IconName::Undo2,
                        if cfg!(target_os = "macos") {
                            "Undo (⌘Z)"
                        } else {
                            "Undo (Ctrl+Z)"
                        },
                        cx,
                    )
                    .debug_selector(|| "undo-create".into())
                    .on_click(move |_, window, cx| {
                        #[cfg(any(test, feature = "reader-test-support"))]
                        {
                            announced
                                .pointer_clicks
                                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        let _ = reader.update(cx, |this, cx| {
                            this.undo_creation(Some(&announced), window, cx)
                        });
                    })
                }),
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(8)).await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if this
                    .creation_undo
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &item))
                {
                    window.remove_notification::<CreationToast>(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn undo_creation(
        &mut self,
        announced: Option<&Arc<CreatedUndo>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.creation_undo.clone() else {
            return;
        };
        if announced.is_some_and(|old| !Arc::ptr_eq(old, &item)) {
            return;
        }
        if self.creation.is_some()
            || self.renaming.is_some()
            || self.trash_pending
            || self.note_move_pending
        {
            self.file_operation_blocked(
                "undo_create",
                "",
                "Finish the current file operation first.",
                cx,
            );
            return;
        }
        let error = if self.vault_root != item.root {
            Some("Open the original vault to undo creation".to_owned())
        } else if self.source_is_dirty(cx) {
            Some("Finish editing before undoing creation; your note was kept".to_owned())
        } else {
            item.verify()
                .err()
                .map(|error| format!("Cannot undo creation: {error}"))
        };
        window.remove_notification::<CreationToast>(cx);
        if let Some(error) = error {
            reader_toast::transient(error, window, cx);
            return;
        }
        self.delete_created_path(item, window, cx);
    }
    pub(super) fn creation_templates(
        &self,
    ) -> anyhow::Result<okilum_core::note_templates::Catalog> {
        let folder = self
            .session_directory
            .as_deref()
            .map(|state| reader_templates::configured_folder(&self.vault_root, state))
            .transpose()?
            .flatten();
        okilum_core::note_templates::Catalog::load_with_folder(&self.vault_root, folder.as_deref())
    }

    #[cfg(any(unix, windows))]
    pub(super) fn create_missing_note(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.missing_note_path(url) else {
            return;
        };
        if self.creation.is_some() || self.trash_pending || self.note_move_pending {
            self.link_notice = Some("Finish or cancel the current file operation first.".into());
            cx.notify();
            return;
        }
        self.clear_hover(cx);
        // Place the input under the nearest existing real parent. Any not-yet-
        // created subdirectories remain editable as a relative suffix.
        let folder = self.tree.creation_parent(Path::new(&path));
        self.new_note(Some(&folder), window, cx);
        if let Some(create) = &self.creation {
            // begin_create may redirect away from the templates directory. Keep
            // the authored destination intact so create-only validation rejects
            // protected targets instead of silently creating a different note.
            let name = Path::new(&path)
                .strip_prefix(&create.folder)
                .unwrap_or(Path::new(&path))
                .to_string_lossy()
                .into_owned();
            create.input.update(cx, |input, cx| {
                input.set_value(name, window, cx);
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
    }

    pub(super) fn new_note(
        &mut self,
        folder: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        // A draft's folder is Okilum's own storage, never a place for files:
        // New there is another untitled draft (#1528).
        if self.current_draft().is_some() {
            self.new_untitled(window, cx);
            return;
        }
        self.begin_create(folder, false, window, cx);
    }
    pub(super) fn new_folder(
        &mut self,
        folder: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        if self.current_draft().is_some() {
            return;
        }
        self.begin_create(folder, true, window, cx);
    }
    fn begin_create(
        &mut self,
        folder: Option<&str>,
        directory: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        if self.trash_pending || self.note_move_pending {
            self.file_operation_blocked(
                "create",
                folder.unwrap_or(""),
                "Finish the current file operation first.",
                cx,
            );
            return;
        }
        if self.loading.as_ref().is_some_and(|l| l.active) || self.session_directory.is_none() {
            self.file_operation_blocked(
                "create",
                folder.unwrap_or(""),
                "Wait for the vault and draft recovery storage before creating files.",
                cx,
            );
            return;
        }
        self.renaming = None;
        self.close_creation_folder_picker(cx);
        let mut previous_cursor = self
            .creation
            .take()
            .map_or_else(|| self.tree.cursor.clone(), |c| c.previous_cursor);
        // In a single-file window a new file belongs beside the file it was
        // created from (#1528), even when browsing moved the tree selection.
        // Explicit destinations and New Folder keep their tree semantics.
        // A project workspace defaults to its folder (#1512). The hidden
        // vault tree keeps its selection for when Files is restored.
        // In Files, use the selected row's folder or the tree root.
        let project_folder = self.active_project_folder_in_vault();
        let root = project_folder
            .clone()
            .unwrap_or_else(|| self.tree.scope().to_owned());
        let source_folder = (self.single_file && !directory)
            .then(|| {
                Path::new(self.selected_file())
                    .parent()
                    .map(okilum_core::vault::note_path)
            })
            .flatten();
        let mut folder = folder
            .map(str::to_owned)
            .or(source_folder)
            .or(project_folder)
            .or_else(|| self.tree.selected_creation_folder())
            .unwrap_or_else(|| root.clone());
        let templates = self.creation_templates();
        // A template opened for inspection must not turn Cmd-N into a write
        // inside the templates collection.
        if templates
            .as_ref()
            .is_ok_and(|catalog| catalog.contains_target(Path::new(&folder)))
        {
            folder = root;
        }
        folder = existing_creation_folder(&self.vault_root, &folder);
        let error = templates.as_ref().err().map(|e| format!("{e:#}"));
        let templates = templates.ok();
        let selected_template = templates.as_ref().and_then(|c| c.default_file());
        if self.project_navigation.active.is_some() {
            // Project has no folder browser (#2222). Show the destination in
            // Files and let Cancel restore the vault browser's selection.
            self.show_vault_files(window, cx);
            previous_cursor = self.tree.cursor.clone();
        }
        self.reveal_in_tree(&folder, window, cx);
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if directory {
                "Folder name"
            } else {
                "Note name"
            })
        });
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.commit_creation(window, cx),
                InputEvent::Change => {
                    if let Some(create) = this.creation.as_mut() {
                        create.error = None;
                    }
                    cx.notify();
                }
                _ => {}
            });
        input.update(cx, |input, cx| input.focus(window, cx));
        let insertion = self.creation_row_index(&folder);
        self.creation = Some(Creation {
            root: self.vault_root.clone(),
            folder,
            directory,
            input,
            error: if directory { None } else { error },
            templates,
            selected_template,
            previous_cursor,
            _subscription: subscription,
        });
        if let Some(error) = self.creation.as_ref().and_then(|c| c.error.clone()) {
            reader_toast::error(error, window, cx);
        }
        self.scroll_tree_to(insertion);
        cx.notify();
    }
    pub(super) fn choose_creation_template(
        &mut self,
        selected: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(create) = self.creation.as_mut() {
            create.selected_template = selected;
            create.error = None;
            create.input.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
        }
    }
    /// Where the inline row for `folder` sits in the tree: under the
    /// folder's row, or first for the tree's root.
    fn creation_row_index(&self, folder: &str) -> usize {
        if folder.is_empty() || folder == self.tree.scope() {
            return 0;
        }
        self.tree
            .rows
            .iter()
            .position(|r| r.path == folder)
            .map_or(0, |i| i + 1)
    }

    /// The inline row's destination changed (its «in: …» list, #1512).
    pub(super) fn set_creation_folder(
        &mut self,
        folder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(create) = self.creation.as_ref() else {
            return;
        };
        if create.root != self.vault_root {
            return;
        }
        let folder = existing_creation_folder(&self.vault_root, folder);
        if create
            .templates
            .as_ref()
            .is_some_and(|catalog| catalog.contains_target(Path::new(&folder)))
        {
            return;
        }
        let input = create.input.clone();
        if let Some(create) = self.creation.as_mut() {
            create.folder = folder.clone();
            create.error = None;
        }
        self.reveal_in_tree(&folder, window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
        let insertion = self.creation_row_index(&folder);
        self.scroll_tree_to(insertion);
        cx.notify();
    }

    pub(super) fn cancel_creation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_creation_folder_picker(cx);
        if let Some(create) = self.creation.take() {
            // The row moved the tree selection to its folder; Cancel puts
            // back what was selected, or nothing (#1512).
            self.tree.cursor = create
                .previous_cursor
                .filter(|path| self.tree.rows.iter().any(|row| &row.path == path));
            self.tree_revealed = self.selected_file().to_owned();
        }
        self.tree_focus.focus(window, cx);
        cx.notify();
    }
    /// A note just created on disk: publish it, open it for editing with the
    /// cursor in its body, select it in the tree and offer Undo. Shared by
    /// the inline New note row and Today's note (#3182).
    pub(super) fn show_created_note(
        &mut self,
        rel: String,
        source: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let created = rel.clone();
        Arc::make_mut(&mut self.vault).register_created_note(&rel);
        // Publish the successful create before the watcher catches up.
        // Its ancestors must exist in the tree for an immediate Cmd-N
        // in this new folder to render a focused, actionable input row.
        self.tree
            .entry_created(&rel, okilum_core::vault::EntryKind::Markdown);
        // Typing starts in the body after the heading, never before
        // the frontmatter (#1117).
        let body = okilum_core::note_files::body_start(&source);
        self.show_written_note(rel, &source, body, window, cx);
        self.announce_creation(&created, Some(source), window, cx);
    }

    /// A note this window just wrote (created, or a daily entry appended,
    /// #3182): show `source` at once, open it for editing with the cursor at
    /// `cursor`, select its row, and publish the change to the index.
    pub(super) fn show_written_note(
        &mut self,
        rel: String,
        source: &str,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let written = rel.clone();
        // New note opened the sidebar for its name row. In a narrow
        // window that sidebar covers the note, so it closes like
        // after any other selection (#1412). The editor takes focus
        // below.
        self.dismiss_sidebar_after_selection(window, cx);
        self.pane.editing = None;
        self.pane.navigation.preparation_generation =
            self.pane.navigation.preparation_generation.wrapping_add(1);
        let document = okilum_core::render::reader_document_from_source(&self.vault, &rel, source);
        self.accept_prepared_document(
            prepared_links::DocumentRequest {
                rel,
                jump: None,
                heading: None,
                history_index: None,
                restore_position: None,
            },
            Ok(document.into()),
            window,
            cx,
        );
        self.edit_created_note(window, cx);
        if let Some(editing) = &self.pane.editing {
            editing
                .input()
                .update(cx, |input, cx| input.set_selected_range(cursor..cursor, cx));
        }
        // Its row is shown and selected whether or not auto-reveal is on
        // (#1762), so the next New note goes beside it.
        let ix = self.tree.reveal(&written);
        if let Some(ix) = self.select_index_folder(&written, ix) {
            self.scroll_tree_to(ix);
        }
        self.tree_revealed = written.clone();
        self.queue_vault_mutation(
            okilum_core::Changes {
                changed: std::collections::BTreeSet::from([written]),
                ..Default::default()
            },
            cx,
        );
    }
    fn commit_creation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(create) = self.creation.as_ref() else {
            return;
        };
        let root = create.root.clone();
        let directory = create.directory;
        let name = create.input.read(cx).value().to_string();
        // The destination may disappear while the inline row is open too.
        let folder = existing_creation_folder(&root, &create.folder);
        let templates = create.templates.clone();
        let selected_template = create.selected_template.clone();
        if !directory && self.leaving_deleted_note(None, cx) {
            self.ask_leaving_deleted_note(
                Box::new(|this, window, cx| this.commit_creation(window, cx)),
                window,
                cx,
            );
            return;
        }
        self.trace_file_operation("create", "start", &name, None, cx);
        let result = (|| -> anyhow::Result<(String, Option<String>)> {
            anyhow::ensure!(
                root == self.vault_root,
                "The open vault changed. Cancel and try again"
            );
            anyhow::ensure!(
                !self.loading.as_ref().is_some_and(|l| l.active),
                "Wait for the vault to finish opening"
            );
            let relative =
                okilum_core::note_files::typed_path(Path::new(&folder), &name, directory)?;
            let rel = okilum_core::vault::note_path(&relative);
            let source = if directory {
                okilum_core::note_files::create_folders(&root, &relative, true)?;
                None
            } else {
                anyhow::ensure!(
                    self.save_source_for_navigation(cx),
                    "Resolve the current note's save before creating another"
                );
                let state = self
                    .session_directory
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("No draft recovery storage"))?;
                let now = time::OffsetDateTime::now_local()
                    .unwrap_or_else(|_| time::OffsetDateTime::now_utc());
                let catalog = templates.as_ref().ok_or_else(|| anyhow::anyhow!("Templates could not be loaded. Cancel and retry after fixing templates.json"))?;
                Some(okilum_core::note_files::create_from_template(
                    &root,
                    &relative,
                    now,
                    &state.join("editor-drafts"),
                    catalog,
                    selected_template.as_deref(),
                )?)
            };
            Ok((rel, source))
        })();
        match result {
            Ok((rel, Some(source))) => {
                self.trace_file_operation("create", "finished", &rel, None, cx);
                self.creation = None;
                self.close_creation_folder_picker(cx);
                self.show_created_note(rel, source, window, cx);
                if let Some(folder) = templates
                    .as_ref()
                    .filter(|catalog| catalog.missing())
                    .map(|catalog| catalog.folder.display().to_string())
                {
                    reader_toast::transient(
                        format!(
                            "Created without a template: the templates folder «{folder}» is not in this vault."
                        ),
                        window,
                        cx,
                    );
                }
            }
            Ok((rel, None)) => {
                self.trace_file_operation("create", "finished", &rel, None, cx);
                self.creation = None;
                self.close_creation_folder_picker(cx);
                // The quick viewer may scan the new empty folder immediately.
                // Publish its identity first so that scan cannot erase the row.
                Arc::make_mut(&mut self.vault).register_created_directory(&rel);
                self.tree
                    .entry_created(&rel, okilum_core::vault::EntryKind::Directory);
                self.reveal_in_tree(&rel, window, cx);
                self.announce_creation(&rel, None, window, cx);
                self.queue_vault_mutation(
                    okilum_core::Changes {
                        directories: std::collections::BTreeSet::from([rel]),
                        ..Default::default()
                    },
                    cx,
                );
            }
            Err(error) => {
                self.trace_file_operation(
                    "create",
                    "failed",
                    &name,
                    Some(&format!("{error:#}")),
                    cx,
                );
                reader_toast::error(format!("{error:#}"), window, cx);
                if let Some(create) = self.creation.as_mut() {
                    create.error = Some(format!("{error:#}"));
                }
            }
        }
        cx.notify();
    }
}

/// Fall back only for missing paths. Existing unsafe or inaccessible entries
/// stay subject to create-only validation and its visible error.
fn existing_creation_folder(root: &Path, folder: &str) -> String {
    let mut path = Path::new(folder);
    while !path.as_os_str().is_empty()
        && std::fs::symlink_metadata(root.join(path))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        path = path.parent().unwrap_or(Path::new(""));
    }
    path.to_string_lossy().into_owned()
}
