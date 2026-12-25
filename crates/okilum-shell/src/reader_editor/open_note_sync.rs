//! The selected document must not wait for a vault/index rebuild (#2486).
use super::*;

#[derive(Clone, PartialEq, Eq)]
struct Selection {
    root: PathBuf,
    rel: String,
    navigation: u64,
    watcher: u64,
    input: Option<EntityId>,
}
impl Selection {
    fn current(reader: &Reader) -> Option<Self> {
        if !reader.document_ready()
            || reader.pane.current_rel.is_empty()
            || reader.pane.built_in_document
            || reader.pane.file_preview.is_some()
            || reader
                .loading
                .as_ref()
                .is_some_and(|load| load.active && !load.published)
        {
            return None;
        }
        Some(Self {
            root: reader.vault_root.clone(),
            rel: reader.pane.current_rel.clone(),
            navigation: reader.pane.navigation.generation,
            watcher: reader.watcher_generation,
            input: reader.pane.editing.as_ref().map(|e| e.input.entity_id()),
        })
    }
}

/// One shallow parent subscription survives atomic replacement of the note's
/// inode. Reads, sibling writes and index activity never refresh this document.
struct Watch {
    selection: Selection,
    _watcher: notify::RecommendedWatcher,
    events: std::sync::mpsc::Receiver<()>,
    first: Option<std::time::Instant>,
    last: Option<std::time::Instant>,
}
impl Watch {
    fn new(selection: Selection) -> anyhow::Result<Self> {
        use notify::Watcher;
        let path = Path::new(&selection.rel);
        anyhow::ensure!(
            path.components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
            "Invalid selected path"
        );
        let root = selection.root.canonicalize()?;
        anyhow::ensure!(root == selection.root, "Opened root was redirected");
        let selected = root.join(path);
        let parent = selected.parent().unwrap();
        anyhow::ensure!(
            parent.canonicalize()? == parent,
            "Selected folder was redirected"
        );
        let watched = selected.clone();
        let (send, events) = std::sync::mpsc::sync_channel(1);
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if event.as_ref().map_or(true, |e| affects_file(e, &watched)) {
                    let _ = send.try_send(());
                }
            })?;
        watcher.watch(parent, notify::RecursiveMode::NonRecursive)?;
        let now = std::time::Instant::now();
        // Registration precedes the first reread, closing the selection/watch gap.
        Ok(Self {
            selection,
            _watcher: watcher,
            events,
            first: Some(now),
            last: Some(now),
        })
    }
    fn changed(&mut self) -> bool {
        let now = std::time::Instant::now();
        if self.events.try_recv().is_ok() {
            self.first.get_or_insert(now);
            self.last = Some(now);
        }
        if self
            .last
            .is_some_and(|t| t.elapsed() >= okilum_core::watch::QUIET_WINDOW)
            || self
                .first
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(1))
        {
            self.first = None;
            self.last = None;
            true
        } else {
            false
        }
    }
}
fn affects_file(event: &notify::Event, path: &Path) -> bool {
    !matches!(event.kind, notify::EventKind::Access(_))
        && (event.need_rescan()
            || event.paths.iter().any(|p| {
                p == path || {
                    #[cfg(target_os = "linux")]
                    {
                        p.parent() == path.parent()
                            && okilum_sync_controller::conflicts::canonical_path(p).as_deref()
                                == Some(path)
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        false
                    }
                }
            }))
}

impl Reader {
    pub(crate) fn has_open_note_watch(&self) -> bool {
        // Navigation guards each callback; the OS subscription owns a path.
        // A same-document render advances navigation too, without replacing
        // that subscription or revoking its authority to reread current bytes.
        self.open_note_watch
            .as_ref()
            .is_some_and(|(root, rel)| *root == self.vault_root && *rel == self.pane.current_rel)
    }

    pub(crate) fn watch_open_note(&mut self, cx: &mut Context<Self>) {
        let handle = self.reader_window;
        cx.spawn(async move |this, cx| {
            let mut watch: Option<Watch> = None;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let Ok(Ok(selection)) = handle.update(cx, |_, _, cx| {
                    this.update(cx, |reader, _| {
                        let selected = Selection::current(reader);
                        if selected.is_none() {
                            reader.open_note_watch = None;
                        }
                        selected
                    })
                }) else {
                    break;
                };
                let Some(selection) = selection else {
                    watch = None;
                    continue;
                };
                let target = selection.clone();
                #[cfg(target_os = "linux")]
                let selection_root = selection.root.clone();
                #[cfg(target_os = "linux")]
                let selection_rel = selection.rel.clone();
                let (next, changed, error, conflicts) = cx
                    .background_executor()
                    .spawn(async move {
                        let mut error = None;
                        if watch.as_ref().is_none_or(|w| w.selection != target) {
                            watch = match Watch::new(target) {
                                Ok(watch) => Some(watch),
                                Err(cause) => {
                                    error = Some(format!(
                                        "Automatic note updates unavailable: {cause}"
                                    ));
                                    None
                                }
                            };
                        }
                        let changed = watch.as_mut().is_some_and(|w| w.changed());
                        #[cfg(target_os = "linux")]
                        let conflicts = if changed {
                            Some(okilum_sync_controller::conflicts::inspect_note(
                                &selection_root,
                                Path::new(&selection_rel),
                            ))
                        } else {
                            None
                        };
                        #[cfg(not(target_os = "linux"))]
                        let conflicts: Option<()> = None;
                        (watch, changed, error, conflicts)
                    })
                    .await;
                watch = next;
                let active = watch.is_some();
                if changed || error.is_some() || active {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |reader, cx| {
                            if Selection::current(reader).as_ref() == Some(&selection) {
                                #[cfg(target_os = "linux")]
                                if let Some(conflicts) = conflicts {
                                    let (copies, complete) = match conflicts {
                                        Ok(inventory) => (inventory.copies, inventory.complete),
                                        Err(_) => (vec![], false),
                                    };
                                    let next_conflicts = Some((
                                        selection.root.clone(),
                                        selection.rel.clone(),
                                        copies,
                                        complete,
                                    ));
                                    if reader.sync_note_conflicts != next_conflicts {
                                        reader.sync_note_conflicts = next_conflicts;
                                        cx.notify();
                                    }
                                }
                                #[cfg(not(target_os = "linux"))]
                                let _ = conflicts;
                                if active && !reader.has_open_note_watch() {
                                    reader.open_note_watch =
                                        Some((selection.root.clone(), selection.rel.clone()));
                                } else if !active {
                                    reader.open_note_watch = None;
                                }
                                if let Some(error) = error {
                                    if reader.link_notice.as_deref() != Some(error.as_str())
                                        && reader.link_notice.is_none()
                                    {
                                        reader.link_notice = Some(error.into());
                                        cx.notify();
                                    }
                                } else if changed {
                                    if reader.link_notice.as_deref().is_some_and(|n| {
                                        n.starts_with("Automatic note updates unavailable:")
                                    }) {
                                        reader.link_notice = None;
                                    }
                                    reader.reconcile_published_document(window, cx);
                                }
                            }
                        });
                    });
                }
            }
        })
        .detach();
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
impl Reader {
    pub(crate) const OPEN_NOTE_SYNC_CONFLICT_NOTICE: &'static str = super::CONFLICT_NOTICE;

    pub(crate) fn open_note_sync_conflict_copy_rel(rel: &str) -> String {
        super::conflict_copy_rel(rel)
    }

    pub(crate) fn open_note_sync_affects_file(event: &notify::Event, path: &Path) -> bool {
        affects_file(event, path)
    }

    pub(crate) fn open_note_sync_input(&self) -> Entity<gpui_component::input::EditorState> {
        self.pane.editing.as_ref().unwrap().input.clone()
    }

    pub(crate) fn open_note_sync_conflict_detected(&self) -> bool {
        self.pane.editing.as_ref().unwrap().conflict_detected
    }

    pub(crate) fn open_note_sync_compare(
        &self,
    ) -> (Entity<EditorState>, bool, bool, Option<String>) {
        let conflict = &self.pane.editing.as_ref().unwrap().conflict;
        let disk = conflict.disk().map(str::to_owned);
        let view = conflict.view().clone();
        (view, conflict.is_open(), conflict.is_outdated(), disk)
    }

    pub(crate) fn open_note_sync_conflict_copy(
        &self,
    ) -> Option<(okilum_shell_editor::projection::SourceStamp, String)> {
        self.pane.editing.as_ref().unwrap().conflict_copy.clone()
    }

    pub(crate) fn open_note_sync_save_pending(&self) -> bool {
        self.pane.editing.as_ref().unwrap().save_pending
    }

    pub(crate) fn open_note_sync_save_count(&self) -> u64 {
        let e = self.pane.editing.as_ref().unwrap();
        e.saves + e.focus_save_requests
    }

    pub(crate) fn open_note_sync_clear_editing(&mut self) {
        self.pane.editing = None;
    }

    pub(crate) fn open_note_sync_save_source_explicit(&mut self, cx: &mut Context<Self>) -> bool {
        self.save_source_explicit(cx)
    }

    pub(crate) fn open_note_sync_request_source_save(&mut self, cx: &mut Context<Self>) {
        self.request_source_save(cx);
    }

    pub(crate) fn open_note_sync_save_source(&mut self, cx: &mut Context<Self>) -> bool {
        self.save_source(cx)
    }

    pub(crate) fn open_note_sync_resolve_source(
        &mut self,
        reload: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolve_source(reload, window, cx);
    }

    pub(crate) fn open_note_sync_scroll_line_to_top(&self, line: usize, cx: &mut App) {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .scroll_line_to_top(line, cx);
    }

    pub(crate) fn open_note_sync_scroll_offset(&self, cx: &App) -> Point<Pixels> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .scroll_offset(cx)
    }

    pub(crate) fn open_note_sync_top_visible_line(&self, cx: &App) -> Option<usize> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .top_visible_line(cx)
    }

    pub(crate) fn open_note_sync_cursor_layout(
        &self,
        cx: &App,
    ) -> Option<(Bounds<Pixels>, Pixels)> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .cursor_layout(cx)
    }
}
